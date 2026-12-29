mod files;
mod overview;
mod people;

use gpui_kit::assets::IconName;
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AnyElement, App, Axis, ClickEvent, Context, DismissEvent, Div, ElementId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, ScrollHandle, Size, StatefulInteractiveElement as _, Styled as _,
    UniformListScrollHandle, Window,
};
use risuko_core::tasks::{DetailParts, TaskDetail, TaskState, TaskView};

use super::acts::{delete_label, is_torrent, toggle_label};
use super::menu::task_menu;
use super::row::{face, row_height, toggle_mark};
use crate::shell::{Command, TaskAct};
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{menu_button, scroll_edge, toast, Btn, Tabs};
use crate::ui::prefs::RowStyle;
use crate::ui::shared::{i18n, AskCore as _, Turn};
use crate::ui::spacing::{gap, inset};
use files::Picks;

const WIDEST: Pixels = px(640.);

// The panel reaches the top of the window at its end, where the window buttons are
fn room_above(cx: &App) -> f32 {
    let is_clear = cfg!(target_os = "macos") && !LayoutDirection::global(cx).is_rtl();
    if is_clear {
        0.
    } else {
        36.
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Tab {
    Overview,
    Files,
    Peers,
    Trackers,
}

pub struct DetailPanel {
    task: TaskView,
    detail: Option<TaskDetail>,
    tab: Tab,
    drawn: Tab,
    picks: Picks,
    turn: Turn,
    unfolded: f32,
    size: Size<Pixels>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    rows: UniformListScrollHandle,
}

impl EventEmitter<DismissEvent> for DetailPanel {}

impl DetailPanel {
    pub fn new(task: TaskView, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            task,
            detail: None,
            tab: Tab::Overview,
            drawn: Tab::Overview,
            picks: Picks::default(),
            turn: Turn::default(),
            unfolded: 0.,
            size: Size::default(),
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            rows: UniformListScrollHandle::new(),
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn task(&self) -> &TaskView {
        &self.task
    }

    pub fn show(&mut self, task: TaskView, window: &mut Window, cx: &mut Context<Self>) {
        if task.gid != self.task.gid {
            self.detail = None;
            self.picks = Picks::default();
            if !self.tabs(&task).contains(&self.tab) {
                self.tab = Tab::Overview;
            }
            self.scroll_up();
        }
        self.task = task;
        self.refresh(window, cx);
        cx.notify();
    }

    pub fn unfold(&mut self, t: f32, size: Size<Pixels>) {
        self.unfolded = t;
        self.size = size;
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.turn.take() {
            return;
        }
        let gid = self.task.gid.clone();
        let asked = gid.clone();
        let parts = DetailParts {
            files: self.tab == Tab::Files,
            peers: self.tab == Tab::Peers,
            options: false,
        };
        cx.ask(
            window,
            |core| async move { core.task_detail(&gid, parts).await },
            move |panel, answer, window, cx| {
                let is_stale = panel.turn.end();
                if asked == panel.task.gid {
                    panel.take(answer, window, cx);
                }
                if is_stale {
                    panel.refresh(window, cx);
                }
            },
        );
    }

    fn take(
        &mut self,
        answer: Result<TaskDetail, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match answer {
            Ok(mut detail) => {
                self.task = detail.task.clone();
                if let Some(files) = &detail.files {
                    self.picks.follow(files, detail.task.state, cx);
                }
                if let Some(last) = self.detail.take() {
                    detail.files = detail.files.or(last.files);
                    detail.peers = detail.peers.or(last.peers);
                }
                self.detail = Some(detail);
                cx.notify();
            }
            Err(error) => {
                // A task that was removed while it was shown needs no message
                if self.detail.is_none() {
                    toast::error(error, window, cx);
                }
                cx.emit(DismissEvent);
            }
        }
    }

    fn scroll_up(&self) {
        self.scroll.set_offset(gpui_kit::Point::default());
        self.rows.scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
    }

    fn select(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.refresh(window, cx);
        cx.notify();
    }

    // The last tab keeps its picks and its place until it has faded out
    fn slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let id = ElementId::from("detail-slot");
        let id = (id, self.task.gid.clone());
        let (tab, slot) = page_slot(id, self.tab, Axis::Horizontal, window, cx);
        if tab != self.drawn {
            self.drawn = tab;
            self.picks.discard(cx);
            self.scroll_up();
        }
        slot
    }

    fn tabs(&self, task: &TaskView) -> Vec<Tab> {
        let mut tabs = vec![Tab::Overview];
        if task.files > 1 {
            tabs.push(Tab::Files);
        }
        if is_torrent(task) {
            tabs.extend([Tab::Peers, Tab::Trackers]);
        }
        tabs
    }

    fn tab_row(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let shown = self.tabs(&self.task);
        if shown.len() < 2 {
            return None;
        }
        let t = i18n(cx);
        let panel = cx.weak_entity();
        let select = move |tab, window: &mut Window, cx: &mut App| {
            let _ = panel.update(cx, |panel, cx| panel.select(tab, window, cx));
        };
        let tabs = shown
            .into_iter()
            .fold(Tabs::new(self.tab, select), |tabs, tab| {
                let (id, label) = match tab {
                    Tab::Overview => ("detail-tab-General", "task.detail-tab-general"),
                    Tab::Files => ("detail-tab-Files", "task.detail-tab-files"),
                    Tab::Trackers => ("detail-tab-Trackers", "task.detail-tab-trackers"),
                    Tab::Peers => ("detail-tab-Peers", "task.detail-tab-peers"),
                };
                tabs.tab(id, t.t(label), tab)
            });
        Some(
            h_flex()
                .flex_row_dir(cx)
                .px(inset::WELL)
                .flex_shrink_0()
                .child(tabs),
        )
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(detail) = &self.detail else {
            return div().into_any_element();
        };
        match self.drawn {
            Tab::Files => self.file_list(cx).into_any_element(),
            Tab::Peers => self.peer_list(cx).into_any_element(),
            Tab::Overview => {
                let width = self.size.width.min(WIDEST) - inset::WELL * 2.;
                self.scrolled(overview::overview(detail, f32::from(width), cx), cx)
            }
            Tab::Trackers => self.scrolled(people::trackers(detail, cx), cx),
        }
    }

    fn scrolled(&self, content: impl IntoElement, cx: &App) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("detail-body-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(inset::WELL)
                    .pb(inset::WELL)
                    .child(content),
            )
            .child(scroll_edge(&self.scroll, cx))
            .into_any_element()
    }

    fn top(&self, shown: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let t = i18n(cx);
        let menu = self.task.clone();
        let more = Btn::icon("detail-menu", IconName::Ellipsis, t.t("task.more-actions"));
        let close = Btn::icon("detail-close", IconName::X, t.t("window.close"))
            .last()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)));
        h_flex()
            .flex_row_dir(cx)
            .h(px(row_height(RowStyle::Card)))
            .flex_shrink_0()
            .px(inset::WELL)
            .gap(gap::PEER)
            .child(face(&self.task, None, cx))
            .child(
                // On the line of the list's own buttons
                h_flex()
                    .flex_row_dir(cx)
                    .self_start()
                    .pt(inset::WELL)
                    .opacity(shown)
                    .child(menu_button(more, move |_, cx| task_menu(&menu, cx)))
                    .child(close),
            )
    }

    fn actions(&self, cx: &App) -> impl IntoElement {
        let t = i18n(cx);
        let task = &self.task;
        let send = |act: TaskAct| {
            let gid = task.gid.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                Command::Task(act, gid.clone()).send(cx);
            }
        };
        let (act, label, mark) = if task.state == TaskState::Complete {
            (TaskAct::Open, "task.open", IconName::ExternalLink)
        } else {
            (
                TaskAct::Toggle,
                toggle_label(task.state),
                toggle_mark(task.state),
            )
        };
        let copy = task.has_link.then(|| {
            Btn::icon("detail-copy", IconName::Link, t.t("task.copy-link"))
                .on_click(send(TaskAct::CopyLink))
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .px(inset::WELL)
            .gap(gap::BOUND)
            .child(
                Btn::new("detail-toggle", t.t(label))
                    .with_icon(mark)
                    .height(28.)
                    .on_click(send(act)),
            )
            .child(
                Btn::icon(
                    "detail-folder",
                    IconName::Folder,
                    t.t("task.show-in-folder"),
                )
                .on_click(send(TaskAct::ShowInFolder)),
            )
            .children(copy)
            .child(div().flex_1())
            .child(
                Btn::icon(
                    "detail-delete",
                    IconName::Trash,
                    t.t(delete_label(task.state)),
                )
                .danger()
                .last()
                .on_click(send(TaskAct::Delete)),
            )
    }
}

impl Focusable for DetailPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = ((self.unfolded - 0.35) / 0.45).clamp(0., 1.);
        let (width, height) = (self.size.width, self.size.height);
        let is_wide = width > WIDEST;
        let above = room_above(cx);
        let slot = self.slot(window, cx);
        v_flex()
            .id("task-detail-content")
            .track_focus(&self.focus)
            .size_full()
            .pt(px(above * self.unfolded))
            .child(self.top(shown, cx))
            .child(
                // Laid out at its final size, the opening card only uncovers it
                v_flex()
                    .w(width)
                    .h(height - px(row_height(RowStyle::Card) + above))
                    .flex_shrink_0()
                    .opacity(shown)
                    .gap(gap::GROUP)
                    .child(self.actions(cx))
                    .children(self.tab_row(cx))
                    .child(
                        slot.flex_1()
                            .min_h_0()
                            .w(if is_wide { WIDEST } else { width })
                            .child(self.body(cx)),
                    ),
            )
    }
}
