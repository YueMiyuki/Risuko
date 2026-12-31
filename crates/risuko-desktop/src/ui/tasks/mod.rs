mod acts;
mod classic_row;
mod detail;
mod feed;
mod flight;
mod gesture;
mod menu;
mod row;
mod selection;
mod toolbar;

use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, AppContext as _, Axis, Bounds, ClickEvent, Context,
    Div, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    UniformListScrollHandle, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::{TaskFilter, TaskQuery, TaskSort, TaskState, TaskView};
use risuko_core::utils::format::bytes_to_size;
use serde::{Deserialize, Serialize};

use crate::shell::{Command, ListAct, TaskAct};
use crate::ui::frame::place_of;
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{empty, menu_button, scroll_edge, search_field, Btn, Header};
use crate::ui::prefs::{RowStyle, TaskRowLayout, TaskToolbarStyle};
use crate::ui::settings;
use crate::ui::shared::{core, i18n, prefs, tr};
use crate::ui::spacing::{gap, inset, page_inset};
use crate::ui::theme::{list_ring, Palette};

pub use acts::{delete, delete_label, name_of, run as act_on, run_batch, toggle_label, Batch};
use classic_row::{classic_row, classic_row_height, make_drag, ClassicWidth};
use detail::DetailPanel;
pub use feed::{may_follow, Answer, TaskFeed};
use flight::Flight;
use gesture::Gesture;
pub use row::{error_text, lines, mark_of, over_end, speed, toggle_mark, ROW_GROUP};
use row::{row, row_height};
use selection::Selection;
use toolbar::{classic_header, classic_toolbar, pagination_bar, ClassicHeaderSpec};

// Narrower lists have no room of their own for the speed and the buttons
const TIGHT: Pixels = px(560.);
const WIDE_META: Pixels = px(740.);

// The rows add a padding of their own
fn list_inset(window: &Window) -> Pixels {
    page_inset(window) - inset::WELL
}

pub struct TasksPage {
    feed: Entity<TaskFeed>,
    search: Entity<InputState>,
    selection: Selection,
    rows: UniformListScrollHandle,
    drawn: Rc<Answer>,
    page: usize,
    drawn_page: usize,
    gesture: Gesture,
    flight: Option<Flight>,
    area: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    _watched: [Subscription; 2],
}

#[derive(Debug, Clone, Default)]
pub struct SavedList {
    filter: TaskFilter,
    search: String,
    tag: String,
}

pub fn title_key(filter: TaskFilter) -> &'static str {
    match filter {
        TaskFilter::All => "task.all",
        TaskFilter::Active => "task.active",
        TaskFilter::Waiting => "task.waiting",
        TaskFilter::Completed => "task.completed",
        TaskFilter::Stopped => "task.stopped",
        TaskFilter::Scheduled => "task.scheduled",
    }
}

#[derive(Serialize, Deserialize)]
struct SavedSort {
    sort_by: TaskSort,
    sort_asc: bool,
}

impl SavedSort {
    fn path(cx: &App) -> PathBuf {
        core(cx).paths.cache_dir.join("task_view_state.json")
    }

    fn load(cx: &App) -> Self {
        let saved = std::fs::read(Self::path(cx)).ok();
        let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
        saved.unwrap_or(Self {
            sort_by: TaskSort::Default,
            sort_asc: true,
        })
    }
}

pub(super) fn page_slice<'a>(tasks: &'a [TaskView], page: usize, cx: &App) -> &'a [TaskView] {
    let layout = prefs(cx).ui_layout();
    if !layout.task_pagination {
        return tasks;
    }
    let size = layout.task_page_size.max(1);
    let total_pages = tasks.len().div_ceil(size).max(1);
    let page = page.clamp(1, total_pages);
    let start = (page - 1) * size;
    let end = start.saturating_add(size).min(tasks.len());
    tasks.get(start..end).unwrap_or_default()
}

impl TasksPage {
    pub fn new(saved: SavedList, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = tr("task.filter-placeholder", cx);
        let text = saved.search.clone();
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .default_value(text)
        });
        let sort = SavedSort::load(cx);
        let query = TaskQuery {
            view: saved.filter,
            text: saved.search,
            tag: saved.tag,
            sort: sort.sort_by,
            descending: !sort.sort_asc,
        };
        let feed = cx.new(|cx| TaskFeed::new(query, window, cx));
        let watched = [
            cx.observe_in(&feed, window, |page, feed, window, cx| {
                page.selection.keep_present(feed.read(cx).tasks());
                if let Some(flight) = page.flight.as_ref().filter(|flight| flight.is_open) {
                    flight
                        .panel
                        .update(cx, |panel, cx| panel.refresh(window, cx));
                }
                cx.notify();
            }),
            cx.subscribe(&search, |page, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = search.read(cx).value().to_string();
                    page.feed
                        .update(cx, |feed, cx| feed.ask(|query| query.text = text, cx));
                    page.start_over();
                }
            }),
        ];
        let drawn = feed.read(cx).answer().clone();
        Self {
            feed,
            search,
            selection: Selection::default(),
            rows: UniformListScrollHandle::new(),
            drawn,
            page: 1,
            drawn_page: 1,
            gesture: Gesture::default(),
            flight: None,
            area: Rc::default(),
            focus: cx.focus_handle().tab_stop(true),
            _watched: watched,
        }
    }

    pub fn feed(&self) -> &Entity<TaskFeed> {
        &self.feed
    }

    pub fn saved(&self, cx: &App) -> SavedList {
        let query = self.feed.read(cx).query();
        SavedList {
            filter: query.view,
            search: query.text.clone(),
            tag: query.tag.clone(),
        }
    }

    pub fn set_shown(&mut self, is_shown: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.feed
            .update(cx, |feed, cx| feed.set_shown(is_shown, cx));
    }

    pub fn is_working(&self, cx: &App) -> bool {
        let counts = self.feed.read(cx).list().counts;
        counts.active > 0 || counts.pending_waiting() > 0 || self.flight.is_some()
    }

    pub fn filter(&self, cx: &App) -> TaskFilter {
        self.feed.read(cx).query().view
    }

    fn start_over(&mut self) {
        self.selection.clear();
        self.page = 1;
        self.rows.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub(super) fn page_tasks<'a>(&'a self, cx: &App) -> &'a [TaskView] {
        page_slice(&self.drawn.list.tasks, self.drawn_page, cx)
    }

    pub(super) fn row_side(&self, window: &Window, cx: &App) -> Pixels {
        let prefs = prefs(cx);
        if prefs.ui_layout().task_row == TaskRowLayout::Classic
            && prefs.row_style() == RowStyle::Card
        {
            page_inset(window)
        } else {
            list_inset(window)
        }
    }

    fn go_page(&mut self, page: usize, cx: &mut Context<Self>) {
        let total = self.drawn.list.tasks.len();
        let size = prefs(cx).ui_layout().task_page_size.max(1);
        let total_pages = total.div_ceil(size).max(1);
        let clamped = page.clamp(1, total_pages);
        if clamped != self.page {
            self.page = clamped;
            self.selection.clear();
            self.rows.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    pub fn show(&mut self, filter: TaskFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.flight = None;
        if filter == self.drawn.query.view {
            self.start_over();
        } else {
            self.selection.clear();
            self.page = 1;
        }
        let change = |query: &mut TaskQuery| {
            query.view = filter;
            query.tag.clear();
            query.text.clear();
        };
        self.feed.update(cx, |feed, cx| feed.ask(change, cx));
        self.clear_search(window, cx);
        cx.notify();
    }

    fn clear_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value(String::new(), window, cx));
    }

    pub fn pick_tag(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        self.start_over();
        let tag = tag.unwrap_or_default();
        self.feed
            .update(cx, |feed, cx| feed.ask(|query| query.tag = tag, cx));
    }

    pub fn run_list(&mut self, act: ListAct, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.selection.in_order(self.feed.read(cx).tasks());
        let gids = || {
            chosen
                .iter()
                .map(|task| task.gid.clone())
                .collect::<Vec<_>>()
        };
        match act {
            ListAct::Refresh => self.feed.update(cx, |feed, cx| feed.refresh(cx)),
            ListAct::Search => self.search.focus_handle(cx).focus(window, cx),
            ListAct::SelectAll => self.select_all(cx),
            ListAct::Pause if !chosen.is_empty() => {
                run_batch(Batch::Pause, Some(gids()), window, cx)
            }
            ListAct::Resume if !chosen.is_empty() => {
                run_batch(Batch::Resume, Some(gids()), window, cx);
            }
            ListAct::Pause | ListAct::Resume => {}
            ListAct::Delete => delete(&chosen, false, window, cx),
            ListAct::DeleteWithFiles => delete(&chosen, true, window, cx),
            ListAct::PauseAll => run_batch(Batch::Pause, None, window, cx),
            ListAct::ResumeAll => run_batch(Batch::Resume, None, window, cx),
            ListAct::ClearFinished => run_batch(Batch::Clear, None, window, cx),
            ListAct::SortBy(sort) => self.sort(|query| query.sort = sort, cx),
            ListAct::TurnOrder(descending) => self.sort(|query| query.descending = descending, cx),
            ListAct::SetPageSize(size) => {
                settings::change_one("ui-task-page-size", size as u64, cx);
                self.start_over();
                cx.notify();
            }
        }
    }

    fn sort(&mut self, change: impl FnOnce(&mut TaskQuery), cx: &mut Context<Self>) {
        self.page = 1;
        self.feed.update(cx, |feed, cx| feed.ask(change, cx));
        let query = self.feed.read(cx).query();
        let sort = SavedSort {
            sort_by: query.sort,
            sort_asc: !query.descending,
        };
        let path = SavedSort::path(cx);
        cx.background_executor()
            .spawn(async move {
                let saved = serde_json::to_vec(&sort).map(|sort| std::fs::write(path, sort));
                drop(saved);
            })
            .detach();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let gids: Vec<String> = self
            .page_tasks(cx)
            .iter()
            .map(|task| task.gid.clone())
            .collect();
        if !gids.is_empty() && gids.iter().all(|gid| self.selection.has(gid)) {
            self.selection.clear();
        } else {
            self.selection.set(gids.into_iter());
        }
        cx.notify();
    }

    pub fn act(&mut self, act: TaskAct, gid: &str, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .flight
            .as_ref()
            .map(|flight| flight.panel.read(cx).task());
        let shown = shown.filter(|task| task.gid == gid).cloned();
        let Some(task) = self.feed.read(cx).task(gid).cloned().or(shown) else {
            return;
        };
        if act == TaskAct::Details {
            self.open_detail(task, window, cx);
        } else {
            act_on(act, &task, window, cx);
        }
    }

    fn open_detail(&mut self, task: TaskView, window: &mut Window, cx: &mut Context<Self>) {
        self.selection.only(&task.gid);
        if let Some(flight) = self.flight.as_mut().filter(|flight| flight.is_open) {
            flight
                .panel
                .update(cx, |panel, cx| panel.show(task, window, cx));
            return;
        }
        let from = self.row_bounds(&task.gid, window, cx);
        let panel = cx.new(|cx| DetailPanel::new(task, window, cx));
        cx.subscribe_in(
            &panel,
            window,
            |page, _, _: &gpui_kit::DismissEvent, window, cx| {
                page.close_detail(window, cx);
            },
        )
        .detach();
        // Escape closes the details from either place
        if flight::is_beside(window) {
            self.focus.focus(window, cx);
        } else {
            panel.focus_handle(cx).focus(window, cx);
        }
        self.flight = Some(Flight::start(panel, from, window, cx));
        cx.notify();
    }

    pub fn close_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(gid) = self.flight.as_ref().map(|flight| flight.gid(cx)) else {
            return false;
        };
        let back_to = self.row_bounds(&gid, window, cx);
        if let Some(flight) = &mut self.flight {
            flight.go_back(back_to);
        }
        self.focus.focus(window, cx);
        cx.notify();
        true
    }

    fn height(&self, window: &Window, cx: &App) -> Pixels {
        let prefs = prefs(cx);
        let base = match prefs.ui_layout().task_row {
            TaskRowLayout::Modern => row_height(prefs.row_style()),
            TaskRowLayout::Classic => classic_row_height(prefs.row_style()),
        };
        window.rem_size() * (base / 16.)
    }

    // Where the row is when no detail takes room from the list, if any of it shows
    fn row_bounds(&self, gid: &str, window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
        let place = self
            .page_tasks(cx)
            .iter()
            .position(|task| task.gid == gid)?;
        let list = self.rows.0.borrow().base_handle.clone();
        let (height, view) = (self.height(window, cx), list.bounds());
        let (area, side) = (self.area.get(), self.row_side(window, cx));
        let top = view.top() + list.offset().y + height * place as f32;
        let row = Bounds::from_corners(
            gpui_kit::point(area.left() + side, top),
            gpui_kit::point(area.right() - side, top + height),
        );
        (row.bottom() > view.top() && row.top() < view.bottom()).then_some(row)
    }

    fn click_row(
        &mut self,
        gid: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.gesture.take_click() || cx.has_active_drag() {
            return;
        }
        self.focus.focus(window, cx);
        let Some(task) = self.feed.read(cx).task(gid).cloned() else {
            return;
        };
        if event.click_count() == 2 {
            let act = match task.state {
                TaskState::Complete => TaskAct::Open,
                TaskState::Waiting | TaskState::Paused => TaskAct::Toggle,
                TaskState::Active
                | TaskState::Seeding
                | TaskState::Checking
                | TaskState::Scheduled
                | TaskState::Error
                | TaskState::Removed => TaskAct::Details,
            };
            self.act(act, gid, window, cx);
            return;
        }
        let tasks = page_slice(&self.drawn.list.tasks, self.drawn_page, cx);
        self.selection.click(gid, event.modifiers(), tasks, cx);
        self.follow_in_detail(window, cx);
        cx.notify();
    }

    fn follow_in_detail(&self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self
            .selection
            .last()
            .and_then(|gid| self.feed.read(cx).task(gid));
        let flight = self.flight.as_ref().filter(|flight| flight.is_open);
        if let (Some(task), Some(flight)) = (chosen.cloned(), flight) {
            flight
                .panel
                .update(cx, |panel, cx| panel.show(task, window, cx));
        }
    }

    fn open_row_menu(
        &mut self,
        gid: &str,
        at: gpui_kit::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selection.has(gid) {
            self.selection.only(gid);
        }
        let menu = match self.feed.read(cx).task(gid) {
            Some(task) if self.selection.len() == 1 => menu::task_menu(task, cx),
            _ => menu::selection_menu(cx),
        };
        cx.notify();
        window.defer(cx, move |window, cx| menu.show(at, window, cx));
    }

    fn press_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key != "escape" && !self.focus.is_focused(window) {
            return;
        }
        let last = self.selection.last().map(str::to_string);
        match (key, last) {
            ("up" | "down", Some(_)) if keys.alt => {
                self.move_by_key(key == "down", window, cx);
            }
            ("up" | "down" | "home" | "end", _) if !keys.secondary(cx) && !keys.alt => {
                let tasks = page_slice(&self.drawn.list.tasks, self.drawn_page, cx);
                let place = self.selection.step(key, keys.shift, tasks);
                let Some(place) = place else {
                    return;
                };
                self.rows.scroll_to_item(place, ScrollStrategy::Nearest);
                self.follow_in_detail(window, cx);
            }
            ("enter", Some(gid)) => self.act(TaskAct::Details, &gid, window, cx),
            ("space", Some(gid)) => self.act(TaskAct::Toggle, &gid, window, cx),
            ("escape", _) if self.flight.is_some() => {
                self.close_detail(window, cx);
            }
            ("escape", _) if !self.selection.is_empty() => self.selection.clear(),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> Header {
        let feed = self.feed.read(cx);
        let (list, query) = (feed.list(), feed.query().clone());
        let count = self.selection.len();
        let is_empty = feed.is_loaded() && feed.tasks().is_empty();
        if prefs(cx).ui_layout().task_toolbar == TaskToolbarStyle::Classic {
            let shown = self.page_tasks(cx);
            let all_selected =
                !shown.is_empty() && shown.iter().all(|task| self.selection.has(&task.gid));
            return classic_header(
                ClassicHeaderSpec {
                    list,
                    query: &query,
                    selected: count,
                    all_selected,
                    is_empty,
                    answers_query: feed.answers_query(),
                },
                window,
                cx,
            );
        }
        let t = i18n(cx);
        let caption = if count > 0 {
            Some(t.t_args("app.soulseek-selected", &[("count", &count.to_string())]))
        } else {
            let is_open = !matches!(query.view, TaskFilter::Completed | TaskFilter::Stopped);
            (is_open && list.total > list.completed && feed.answers_query()).then(|| {
                let (done, total) = (bytes_to_size(list.completed), bytes_to_size(list.total));
                ltr_value(t.locale(), &format!("{done} / {total}"))
            })
        };
        let tags = list.tags.clone();
        let can_clear = matches!(query.view, TaskFilter::Completed | TaskFilter::Stopped);
        let (resume, pause) = if count > 0 {
            (ListAct::Resume, ListAct::Pause)
        } else {
            (ListAct::ResumeAll, ListAct::PauseAll)
        };
        let label = |all: &str, chosen: &str| t.t(if count > 0 { chosen } else { all });
        let act = |act: ListAct| {
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                Command::List(act).send(cx);
            }
        };
        Header::new(t.t(title_key(query.view)))
            .caption(caption)
            .search(200., search_field(&self.search, cx))
            .children((count > 0).then(|| {
                let label = t.t("task.delete-selected-tasks");
                Btn::icon("hdr-delete-selected", IconName::Trash, label)
                    .danger()
                    .on_click(|event, _, cx| {
                        let act = if event.modifiers().shift {
                            ListAct::DeleteWithFiles
                        } else {
                            ListAct::Delete
                        };
                        Command::List(act).send(cx);
                    })
            }))
            .child(
                Btn::icon(
                    "btn-resume-all",
                    IconName::Play,
                    label("task.resume-all-task", "task.resume-selected-tasks"),
                )
                .disabled(is_empty)
                .on_click(act(resume)),
            )
            .child(
                Btn::icon(
                    "btn-pause-all",
                    IconName::Pause,
                    label("task.pause-all-task", "task.pause-selected-tasks"),
                )
                .disabled(is_empty)
                .on_click(act(pause)),
            )
            .child(menu_button(
                Btn::icon("list-menu", IconName::Ellipsis, t.t("task.more-actions")).last(),
                move |_, cx| menu::list_menu(&query, &tags, can_clear, cx),
            ))
    }

    fn nothing_here(&self, cx: &mut Context<Self>) -> AnyElement {
        let feed = self.feed.read(cx);
        if !feed.is_loaded() {
            return div().into_any_element();
        }
        let query = &self.drawn.query;
        let is_narrowed = !query.text.is_empty() || !query.tag.is_empty();
        if is_narrowed {
            let page = cx.weak_entity();
            let clear = Btn::new("empty-clear-filter", tr("task.clear-filter", cx)).on_click(
                move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.clear_search(window, cx);
                        page.pick_tag(None, cx);
                        let clear = |query: &mut TaskQuery| query.text.clear();
                        page.feed.update(cx, |feed, cx| feed.ask(clear, cx));
                    });
                },
            );
            let text = tr("app.flyout-no-match", cx);
            return empty(IconName::SearchX, text, Some(clear), cx).into_any_element();
        }
        empty(IconName::Inbox, tr("task.no-task", cx), None, cx).into_any_element()
    }

    fn visible_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (height, side) = (self.height(window, cx), self.row_side(window, cx));
        let prefs = prefs(cx);
        let style = prefs.row_style();
        let row_layout = prefs.ui_layout().task_row;
        let away = self.flight.as_ref().and_then(|flight| flight.row_away(cx));
        let width = self.rows.0.borrow().base_handle.bounds().size.width;
        let is_tight = width > px(0.) && width < TIGHT;
        let is_wide = width == px(0.) || width >= WIDE_META;
        let can_move = self.can_move(cx);
        let all = self.page_tasks(cx).to_vec();
        let tasks: Vec<TaskView> = all.get(range).unwrap_or_default().to_vec();
        let py = match (row_layout, style) {
            (TaskRowLayout::Classic, RowStyle::Card) => gap::BOUND,
            (TaskRowLayout::Classic, RowStyle::Compact) => px(0.),
            (TaskRowLayout::Modern, _) => gap::BOUND / 2.,
        };
        let build = |task: TaskView| {
            let is_selected = self.selection.has(&task.gid);
            let outer_grip = (row_layout == TaskRowLayout::Modern
                && can_move
                && gesture::group_of(&task).is_some())
            .then(|| gesture::grip(&task, &self.selection, &all, side, cx))
            .flatten();
            let content = match row_layout {
                TaskRowLayout::Modern => {
                    row(&task, style, is_selected, is_tight, cx).into_any_element()
                }
                TaskRowLayout::Classic => {
                    let drag = can_move
                        .then(|| make_drag(&task, &self.selection, &all, cx))
                        .flatten();
                    let w = ClassicWidth { is_tight, is_wide };
                    classic_row(&task, style, is_selected, w, drag, cx)
                }
            };
            let (clicked, pressed) = (task.gid.clone(), task.gid.clone());
            div()
                .id(SharedString::from(format!("task-row-{}", task.gid)))
                .role(Role::ListItem)
                .aria_label(acts::name_of(&task, cx))
                .aria_selected(is_selected)
                .group(gesture::GRIP_GROUP)
                .relative()
                .w_full()
                .h(height)
                .px(side)
                .py(py)
                .when(away.as_ref() == Some(&task.gid), |el| el.opacity(0.))
                .on_click(cx.listener(move |page, event, window, cx| {
                    page.click_row(&clicked, event, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |page, event: &gpui_kit::MouseDownEvent, window, cx| {
                        page.open_row_menu(&pressed, event.position, window, cx);
                    }),
                )
                .child(content)
                .children(outer_grip)
                .test_support()
                .into_any_element()
        };
        tasks.into_iter().map(build).collect()
    }

    // The rows of the last filter stay until they have faded out
    fn slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let answer = self.feed.read(cx).answer().clone();
        let filter = answer.query.view;
        let next = place_of(filter);
        let (at, slot) = page_slot("task-list-slot", next, Axis::Vertical, window, cx);
        if at == next {
            if filter != self.drawn.query.view {
                self.rows.scroll_to_item(0, ScrollStrategy::Top);
                self.page = 1;
                self.drawn_page = 1;
            }
            self.drawn = answer;
        }
        slot
    }

    fn page_slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (Div, usize, usize) {
        let layout = prefs(cx).ui_layout();
        let total = self.drawn.list.tasks.len();
        if !layout.task_pagination {
            self.page = 1;
            self.drawn_page = 1;
            return (div(), 1, 1);
        }
        let size = layout.task_page_size.max(1);
        let total_pages = total.div_ceil(size).max(1);
        self.page = self.page.clamp(1, total_pages);
        let (at, slot) = page_slot("task-page-slot", self.page, Axis::Horizontal, window, cx);
        self.drawn_page = at.clamp(1, total_pages);
        (slot, self.page, total_pages)
    }

    fn body(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let count = self.page_tasks(cx).len();
        if count == 0 {
            return self.nothing_here(cx);
        }
        let list = uniform_list(
            "task-list",
            count,
            cx.processor(|page, range, window, cx| page.visible_rows(range, window, cx)),
        )
        .track_scroll(&self.rows)
        .size_full();
        let p = Palette::current(cx);
        let layout = prefs(cx).ui_layout();
        let pad_top = layout.chrome_borders && layout.task_toolbar == TaskToolbarStyle::Inline;
        let has_cursor = !self.selection.is_empty();
        let area = div()
            .id("task-list-area")
            .role(Role::List)
            .track_focus(&self.focus)
            .focus_visible(move |style| list_ring(style, has_cursor, &p))
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(pad_top, |el| el.pt(inset::CONTROL))
            .child(list)
            .child(scroll_edge(&self.rows.0.borrow().base_handle, cx));
        gesture::follow_pointer(area, cx)
            .children(self.gesture.marks(self, window, cx))
            .into_any_element()
    }
}

impl Focusable for TasksPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TasksPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let layout = prefs(cx).ui_layout();
        let is_rtl = LayoutDirection::global(cx).is_rtl();
        let area = self.area.clone();
        let shown = self
            .flight
            .as_mut()
            .and_then(|flight| flight.draw(area.get(), is_rtl, window, cx));
        if shown.is_none() {
            self.flight = None;
        }
        let (room, detail) = shown.unzip();
        let list = self.slot(window, cx);
        let (page_anim, current_page, total_pages) = self.page_slot(window, cx);
        let toolbar = (layout.task_toolbar == TaskToolbarStyle::Classic).then(|| {
            let feed = self.feed.read(cx);
            classic_toolbar(
                &self.search,
                feed.query(),
                &feed.list().tags,
                layout.task_pagination,
                layout.task_page_size,
                window,
                cx,
            )
        });
        let pagination = (layout.task_pagination && !self.drawn.list.tasks.is_empty()).then(|| {
            let show_size = layout.task_toolbar == TaskToolbarStyle::Inline;
            let weak = cx.weak_entity();
            pagination_bar(
                current_page,
                total_pages,
                layout.task_page_size,
                show_size,
                window,
                cx,
                move |next, _, cx| {
                    let _ = weak.update(cx, |page, cx| page.go_page(next, cx));
                },
            )
        });
        div()
            .id("tasks-page")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .on_prepaint(move |bounds, window, _| {
                if area.replace(bounds) != bounds {
                    window.refresh();
                }
            })
            .on_key_down(cx.listener(Self::press_key))
            .child(
                v_flex()
                    .size_full()
                    .pe(room.unwrap_or_default(), cx)
                    .child(self.header(window, cx))
                    .children(toolbar)
                    .child(
                        v_flex().flex_1().min_h_0().overflow_hidden().child(
                            list.flex().flex_col().flex_1().min_h_0().child(
                                page_anim
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .child(self.body(window, cx)),
                            ),
                        ),
                    )
                    .children(pagination),
            )
            .children(detail)
    }
}
